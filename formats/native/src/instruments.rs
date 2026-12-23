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
    fn thread(&mut self, n: Element<'a>) -> Result<Value> {
        let mut thread = json!({});
        if let Some(tid) = self.child(n, "tid")? {
            thread["worker"] = json!(number(tid)?);
        }
        if let Some(process) = self.child(n, "process")?
            && let Some(pid) = self.child(process, "pid")?
        {
            thread["pid"] = json!(number(pid)?);
        }
        if let Some(id) = n.attribute("id") {
            thread["dictionary"] = json!(id);
        }
        Ok(thread)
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

fn measure(row: &mut Value, key: &str, value: u64, unit: &str) {
    row[key] = json!(value);
    row["units"][key] = json!(unit);
}

// Instruments sometimes reports more on-core time than the call lasted.
// Preserve each measurement. A missing component is unknown, even when
// the other one alone already exceeds the duration.
fn syscall_time(row: &mut Value) {
    let on_core = row["on_core_ns"].as_u64();
    let waiting = row["waiting_ns"].as_u64();
    let reported: u128 = [on_core, waiting]
        .into_iter()
        .flatten()
        .map(u128::from)
        .sum();
    let status = match row["duration_ns"].as_u64().map(u128::from) {
        Some(duration) if reported > duration => {
            row["syscall_timing_warning"] = json!(
                "reported times exceed the call duration. do not use them to divide the interval"
            );
            "exceeds duration"
        }
        Some(duration) if on_core.is_some() && waiting.is_some() => {
            if reported == duration {
                "matches duration"
            } else {
                "below duration"
            }
        }
        _ => "incomplete",
    };
    row["syscall_timing"] = json!(status);
}

// The scheduling table supplies the duration and the other thread, if known.
// Never extend an interval to the next event or interpret a wakeup as ownership.
fn schedule(row: &mut Value, peers: Vec<(&str, Value)>) {
    if let Some(ns) = row["duration_ns"].as_u64() {
        let field = match row["state"].as_str() {
            Some("Running") => Some("running_ns"),
            Some("Runnable") => Some("runnable_ns"),
            Some("Blocked") => Some("blocked_ns"),
            Some("Interrupted") => Some("interrupted_ns"),
            _ => None,
        };
        if let Some(field) = field {
            measure(row, field, ns, "ns");
        }
    }
    if peers.is_empty() || !row["worker"].is_u64() {
        return;
    }
    let subject = json!({"worker":row["worker"],"pid":row["thread_pid"],"dictionary":row["dictionary"]["thread"]});
    let mut links = vec![];
    for (key, peer) in peers {
        if !peer["worker"].is_u64() {
            continue;
        }
        let (relation, from, to) = match key {
            "made-runnable-by-thread" => ("made_runnable", &peer, &subject),
            "preempted-by-thread" => ("preempted", &peer, &subject),
            "yielded-to-thread" => ("yielded_to", &subject, &peer),
            _ => continue,
        };
        links.push(
            json!({"type":relation,"from":from,"to":to,"authority":"instruments.thread-state",
            "field":key,"identity_scope":"export dictionary"}),
        );
    }
    if !links.is_empty() {
        row["links"] = Value::Array(links);
    }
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
    if row["native"]["core"].is_string() {
        row["core_type"] = row["native"]["core"].clone();
    }
    Ok(())
}

fn vector(n: Element<'_>) -> Result<Vec<u64>> {
    let values = n
        .text()
        .context("missing counter values")?
        .split_whitespace()
        .map(str::parse::<u64>)
        .take(257)
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(
        !values.is_empty() && values.len() <= 256,
        "invalid counter vector"
    );
    Ok(values)
}

// The template emits overlapping aggregations at different resolutions.
// Keep both native numeric fields. A process decimal can exceed one and
// does not have the same definition as a thread's average fraction.
fn process_metric(row: &mut Value) -> Result<()> {
    row["scope"] = json!("process");
    row["aggregation"] = json!("overlapping CPU Counters buckets, separate by is_precise");
    row["metric"] = row["native"]["metric-name"].clone();
    if let Some(n) = row["native"]["metric-value-int"].as_str() {
        row["reported_integer"] = json!(n.parse::<u64>()?);
        if row["metric"] == "cycle" {
            row["units"]["reported_integer"] = json!("cycles");
        }
    }
    if let Some(n) = row["native"]["metric-value-double"].as_str() {
        let decimal = n.parse::<f64>()?;
        ensure!(decimal.is_finite(), "nonfinite CPU metric");
        row["reported_decimal"] = json!(decimal);
    }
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
            let mut peers = vec![];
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
                        row["counter_values"] = json!(vector(n)?);
                        row["scope"] = json!("core");
                        row["mode"] = json!("sampling");
                        row["counter_mapping"] = json!("template-specific, unassigned slots");
                    }
                    "uint64-array"
                        if *key == "value"
                            && matches!(
                                name,
                                "CounterMetricByThread"
                                    | "CounterMetricByCore"
                                    | "CounterMetricAggregatedForProcess"
                            ) =>
                    {
                        row["metric_values"] = json!(vector(n)?);
                        row["metric_mapping"] = json!("template-specific, unassigned slots");
                        row["scope"] = json!(match name {
                            "CounterMetricByThread" => "thread",
                            "CounterMetricByCore" => "core",
                            _ => "process",
                        });
                    }
                    "uint64-array"
                        if *key == "core-ratios"
                            && matches!(name, "CoreTypeByThread" | "CoreTypeByProcess") =>
                    {
                        row["core_ratios"] = json!(vector(n)?);
                        row["core_mapping"] =
                            json!("template-specific, unassigned slots and scale");
                    }
                    "core-type" if name == "CoreTypeByThread" && *key == "core-type" => {
                        row["core_type"] = json!(n.text());
                    }
                    "boolean" if *key == "is-precise" => match n.text() {
                        Some("1") => row["is_precise"] = json!(true),
                        Some("0") => row["is_precise"] = json!(false),
                        _ => {}
                    },
                    "core"
                        if *key == "core-index"
                            || matches!(
                                (name, *key),
                                ("thread-state" | "CounterMetricByThread", "core")
                                    | ("context-switch", "cpu")
                            ) =>
                    {
                        row["core_index"] = json!(number(n)?);
                        row["core_label"] = json!(n.attribute("fmt"));
                    }
                    "thread" if *key == "thread" => {
                        let thread = table.thread(n)?;
                        if let Some(pid) = thread.get("pid") {
                            row["thread_pid"] = pid.clone();
                        }
                        if let Some(tid) = thread.get("worker") {
                            row["worker"] = tid.clone();
                        }
                    }
                    "thread"
                        if name == "thread-state"
                            && matches!(
                                *key,
                                "made-runnable-by-thread"
                                    | "preempted-by-thread"
                                    | "yielded-to-thread"
                            ) =>
                    {
                        peers.push((*key, table.thread(n)?));
                    }
                    "thread-state" if name == "thread-state" && *key == "state" => {
                        row["state"] = json!(n.text())
                    }
                    "sched-event" if name == "context-switch" && *key == "event" => {
                        row["transition"] = json!(n.text())
                    }
                    "sched-priority"
                        if matches!(name, "thread-state" | "context-switch")
                            && *key == "priority" =>
                    {
                        if let Some(priority) = n.text().and_then(|s| s.parse::<i64>().ok()) {
                            row["priority"] = json!(priority);
                        }
                    }
                    "narrative" if name == "context-switch" && *key == "note" => {
                        if let Some(addr) = table.child(n, "address")? {
                            row["note_address"] = json!(addr.text());
                        }
                    }
                    "duration-on-core" if name == "syscall" && *key == "cputime" => {
                        measure(&mut row, "on_core_ns", number(n)?, "ns")
                    }
                    "duration-waiting" if name == "syscall" && *key == "waittime" => {
                        measure(&mut row, "waiting_ns", number(n)?, "ns")
                    }
                    "size-in-bytes" if name == "FsSyscall" => match *key {
                        "lwrites" => measure(&mut row, "logical_write_bytes", number(n)?, "bytes"),
                        "lreads" => measure(&mut row, "logical_read_bytes", number(n)?, "bytes"),
                        "bytes" => measure(&mut row, "other_filesystem_bytes", number(n)?, "bytes"),
                        _ => {}
                    },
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
                "thread-state" => schedule(&mut row, peers),
                "syscall" => syscall_time(&mut row),
                "context-switch"
                    if row["transition"] == "Wait" && row["note_address"].is_string() =>
                {
                    row["wait_event_address"] = row["note_address"].take();
                }
                "MetricTableForThread" => thread_metric(&mut row)?,
                "MetricAggregationForProcess" => process_metric(&mut row)?,
                "CoreTypeByThread" => row["scope"] = json!("thread"),
                "CoreTypeByProcess" => row["scope"] = json!("process"),
                "CountingModeSamples" if row["native"]["weight"].is_string() => {
                    row["value"] = json!(row["native"]["weight"].as_str().unwrap().parse::<u64>()?);
                    row["unit"] = json!("ns");
                    row["remark"] = row["native"]["remark"].clone();
                    row["scope"] = json!("thread");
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
fn syscall_component_conflicts_preserve_reported_values_and_interval() {
    let xml = br#"<trace-query-result><node><schema name="syscall">
      <col><mnemonic>start</mnemonic></col><col><mnemonic>duration</mnemonic></col>
      <col><mnemonic>cputime</mnemonic></col><col><mnemonic>waittime</mnemonic></col>
      <col><mnemonic>call</mnemonic></col></schema>
      <row><start-time>10</start-time><duration>6708</duration>
        <duration-on-core fmt="1.00 ms">1002083</duration-on-core><sentinel/><syscall>BSC_open</syscall></row>
      <row><start-time>20</start-time><duration>8</duration>
        <duration-on-core>7</duration-on-core><duration-waiting>2</duration-waiting><sentinel/></row>
      <row><start-time>30</start-time><duration>8</duration>
        <duration-on-core>8</duration-on-core><duration-waiting>0</duration-waiting><sentinel/></row>
      <row><start-time>40</start-time><duration>8</duration>
        <duration-on-core>8</duration-on-core><sentinel/><sentinel/></row>
      <row><start-time>50</start-time><duration>8</duration>
        <duration-on-core>5</duration-on-core><duration-waiting>1</duration-waiting><sentinel/></row>
      </node></trace-query-result>"#;
    let rows = decode(xml).unwrap();
    assert_eq!(rows[0]["native"]["call"], "BSC_open");
    assert_eq!(rows[0]["formatted"]["cputime"], "1.00 ms");
    assert_eq!(rows[0]["native"]["cputime"], "1002083");
    assert_eq!(rows[0]["units"]["on_core_ns"], "ns");
    assert_eq!(rows[0]["end_ns"], 6718);
    assert!(rows[0].get("waiting_ns").is_none());
    assert_eq!(
        rows.iter()
            .map(|r| r["on_core_ns"].as_u64().unwrap())
            .sum::<u64>(),
        1002111
    );
    assert_eq!(rows[0]["syscall_timing"], "exceeds duration");
    assert_eq!(rows[1]["syscall_timing"], "exceeds duration");
    assert!(
        rows[..2]
            .iter()
            .all(|r| r["syscall_timing_warning"].is_string())
    );
    assert_eq!(rows[2]["syscall_timing"], "matches duration");
    assert_eq!(rows[3]["syscall_timing"], "incomplete");
    assert_eq!(rows[4]["syscall_timing"], "below duration");
    assert!(
        rows[2..]
            .iter()
            .all(|r| r.get("syscall_timing_warning").is_none())
    );
}

#[test]
fn syscall_component_check_needs_a_duration_and_cannot_wrap() {
    let mut row = json!({"on_core_ns":u64::MAX,"waiting_ns":1});
    syscall_time(&mut row);
    assert_eq!(row["syscall_timing"], "incomplete");
    row["duration_ns"] = json!(u64::MAX);
    syscall_time(&mut row);
    assert_eq!(row["syscall_timing"], "exceeds duration");
}

#[test]
fn wakeup_needs_a_reported_peer_and_does_not_imply_an_owner() {
    let xml = br#"<trace-query-result><node><schema name="thread-state">
        <col><mnemonic>state</mnemonic></col><col><mnemonic>duration</mnemonic></col>
        <col><mnemonic>thread</mnemonic></col><col><mnemonic>made-runnable-by-thread</mnemonic></col>
        <col><mnemonic>yielded-to-thread</mnemonic></col></schema>
        <row><thread-state>Runnable</thread-state><duration>42</duration>
          <thread id="a"><tid>11</tid><process><pid>3</pid></process></thread>
          <thread id="b"><tid>22</tid><process><pid>4</pid></process></thread><sentinel/></row>
        <row><thread-state>Blocked</thread-state><duration>17</duration>
          <thread ref="a"/><sentinel/><sentinel/></row>
        <row><thread-state>Running</thread-state><sentinel/>
          <thread ref="a"/><sentinel/><thread ref="b"/></row>
        </node></trace-query-result>"#;
    let rows = decode(xml).unwrap();
    assert_eq!(rows[0]["runnable_ns"], 42);
    assert_eq!(rows[0]["links"][0]["from"]["worker"], 22);
    assert_eq!(rows[0]["links"][0]["to"]["pid"], 3);
    assert!(rows[0].get("owner").is_none());
    assert_eq!(rows[1]["blocked_ns"], 17);
    assert!(rows[1].get("links").is_none());
    assert!(rows[2].get("running_ns").is_none());
    assert_eq!(rows[2]["links"][0]["type"], "yielded_to");
    assert_eq!(rows[2]["links"][0]["to"]["worker"], 22);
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
            if matches!(
                table.attribute("schema"),
                Some("kdebug-counters-with-time-sample" | "kdebug-counters-with-kdebug-sample")
            ) {
                row["mode"] = json!("sampling");
                if let Some(mode) = table.attribute("counting-mode") {
                    row["counting_mode"] = json!(mode);
                    if mode.split_whitespace().last() == Some("EL0") {
                        row["privilege_filter"] = json!("user");
                    }
                }
                if let Some(period) = table
                    .attribute("sample-rate-micro-seconds")
                    .and_then(|v| v.parse::<u64>().ok())
                    .and_then(|v| v.checked_mul(1000))
                    .filter(|&v| v > 0)
                {
                    row["nominal_period_ns"] = json!(period);
                }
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

#[test]
fn cpu_counter_sampling_options_keep_native_units_and_unknown_levels() {
    let rows = contents(br#"<trace-toc><run><data>
        <table schema="kdebug-counters-with-time-sample" counting-mode="bottleneck bottlenecks EL0" sample-rate-micro-seconds="1000"/>
        <table schema="kdebug-counters-with-kdebug-sample" counting-mode="unknown" sample-rate-micro-seconds="18446744073709551615"/>
        </data></run></trace-toc>"#).unwrap();
    assert_eq!(rows[1]["native"]["sample-rate-micro-seconds"], "1000");
    assert_eq!(rows[1]["nominal_period_ns"], 1_000_000);
    assert_eq!(rows[1]["privilege_filter"], "user");
    assert_eq!(rows[2]["counting_mode"], "unknown");
    assert!(rows[2].get("privilege_filter").is_none());
    assert!(rows[2].get("nominal_period_ns").is_none());
}

#[test]
fn counter_process_buckets_and_core_slots_remain_distinct_from_thread_fractions() {
    let rows = decode(br#"<trace-query-result>
        <node><schema name="MetricAggregationForProcess">
        <col><mnemonic>metric-name</mnemonic></col><col><mnemonic>metric-value-double</mnemonic></col>
        <col><mnemonic>is-precise</mnemonic></col></schema>
        <row><string id="1">delivery</string><fixed-decimal>1.080904384</fixed-decimal><boolean>0</boolean></row>
        <row><string ref="1"/><fixed-decimal>0.376038067</fixed-decimal><boolean>1</boolean></row></node>
        <node><schema name="CoreTypeByThread">
        <col><mnemonic>core-type</mnemonic></col><col><mnemonic>core-ratios</mnemonic></col></schema>
        <row><sentinel/><uint64-array>1589168 0</uint64-array></row>
        <row><core-type>Performance</core-type><sentinel/></row></node>
        </trace-query-result>"#).unwrap();
    assert_eq!(rows[0]["scope"], "process");
    assert_eq!(rows[0]["reported_decimal"], 1.080904384);
    assert_eq!(rows[0]["is_precise"], false);
    assert_eq!(rows[1]["is_precise"], true);
    assert!(rows[0].get("value").is_none());
    assert!(rows[2].get("core_type").is_none());
    assert_eq!(rows[2]["core_ratios"], json!([1589168, 0]));
    assert_eq!(rows[3]["core_type"], "Performance");
    assert_eq!(rows[3]["scope"], "thread");
}
