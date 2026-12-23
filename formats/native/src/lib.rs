//! Apple's sample v7 report carries aggregate inclusive thread stacks.
//! A leaf remainder is wall sample weight. There is no point timestamp.
pub mod dwarf;
pub mod gpu;
pub mod instruments;
pub mod metal;
pub mod nettop;
mod nsight;
pub mod symbols;
pub mod windows;
use anyhow::{Context, Result, ensure};
pub use nsight::{ncu, nsys};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn address(text: &str) -> Result<u64> {
    Ok(u64::from_str_radix(
        text.trim()
            .strip_prefix("0x")
            .context("missing address prefix")?,
        16,
    )?)
}

struct Node {
    indent: usize,
    frame: Value,
    inclusive: u64,
    remaining: u64,
    line: usize,
    bytes: usize,
}

fn close(
    stack: &mut Vec<Node>,
    worker: u64,
    rows: &mut Vec<Value>,
    budget: &mut usize,
) -> Result<()> {
    let node = stack.last().unwrap();
    if node.remaining > 0 {
        let bytes = stack.iter().map(|n| n.bytes).sum::<usize>();
        *budget = budget
            .checked_sub(bytes + 256)
            .context("native stack projection exceeds limit")?;
        let path = stack.iter().skip(1).map(|n| &n.frame).collect::<Vec<_>>();
        rows.push(json!({"kind":"macos.sample.aggregate","name":"wall","unit":"count",
            "worker":worker,"stack":path,"value":node.remaining,"inclusive":node.inclusive,"line":node.line}));
    }
    stack.pop();
    Ok(())
}

pub fn sample(bytes: &[u8]) -> Result<Vec<Value>> {
    let text = std::str::from_utf8(bytes)?;
    // A cold launch can produce a complete call graph with this explicit
    // footer. Truncation without either footer is still a malformed report.
    let (before, images, missing_images) = match text.split_once("\nBinary Images:") {
        Some((head, images)) => (head, images, false),
        None => (
            text.trim_end()
                .strip_suffix("\nBinary images description not available")
                .context("missing binary images")?,
            "",
            true,
        ),
    };
    let (header, graph) = before
        .split_once("\nCall graph:")
        .context("missing call graph")?;
    let metadata = header
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, v)| (key.trim(), v.trim()))
        .collect::<BTreeMap<_, _>>();
    ensure!(
        metadata.get("Report Version") == Some(&"7"),
        "unsupported sample report version"
    );
    // The report names the process architecture, not the CPU selected
    // by a later reader. Keep it separate from a debug image's own arch.
    let process_arch = match metadata
        .get("Code Type")
        .and_then(|s| s.split_whitespace().next())
    {
        Some("ARM64" | "ARM64E" | "ARM-64") => Some("Aarch64"),
        Some("X86-64" | "X86_64") => Some("X86_64"),
        Some("X86") => Some("I386"),
        _ => None,
    };
    let image = Regex::new(
        r"^\s*(0x[[:xdigit:]]+)\s+-\s+(0x[[:xdigit:]]+)\s+.*?<([[:xdigit:]]{8}(?:-[[:xdigit:]]{4}){3}-[[:xdigit:]]{12})>\s+(.+)$",
    )?;
    let thread = Regex::new(r"^(\s*)([0-9]+) Thread_([0-9]+)(.*)$")?;
    let frame = Regex::new(
        r"^([ +|:!]*)([0-9]+) (.+?)\s+\(in (.+?)\)(?:\s+load address 0x[[:xdigit:]]+)?(?: \+ ([^\[]+))?\s+\[([^\]]+)\](?:\s+(.+))?$",
    )?;
    let mut mappings = BTreeMap::new();
    let mut rows = vec![
        json!({"kind":"macos.sample.report","decoder":"sample-v7","metadata":metadata,"scope":"thread wall stack counts, no per-sample timestamps"}),
    ];
    for line in images.lines().filter(|s| !s.trim().is_empty()) {
        ensure!(
            line.len() <= 65536 && mappings.len() < 100_000,
            "sample image limit exceeded"
        );
        let item = image.captures(line).context("invalid binary image entry")?;
        let lo = address(&item[1])?;
        let hi = address(&item[2])?;
        let uuid = item[3].to_ascii_uppercase();
        ensure!(
            lo <= hi && mappings.insert(lo, (hi, uuid.clone())).is_none(),
            "invalid image range"
        );
        rows.push(json!({"kind":"macos.sample.image","load":lo,"end":hi,"uuid":uuid,"path":item[4].trim()}));
    }
    if missing_images {
        rows[0]["images_unavailable"] = json!("sample reported no binary image description");
    } else {
        ensure!(!mappings.is_empty(), "no sample images");
    }
    let mut end = None;
    for (&lo, (hi, _)) in &mappings {
        ensure!(
            end.is_none_or(|last| lo > last),
            "overlapping sample images"
        );
        end = Some(*hi);
    }
    let mut stack = Vec::<Node>::new();
    let mut worker = 0;
    let mut budget = 96usize * 1024 * 1024;
    let first_line = header.lines().count() + 1;
    let mut frame_count = 0;
    for (i, line) in graph.lines().enumerate() {
        if line.starts_with("Total number in stack") || line.starts_with("Sort by top") {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        ensure!(
            line.len() <= 65536 && rows.len() < 500_000,
            "sample report limit exceeded"
        );
        let location = first_line + i + 1;
        if let Some(item) = thread.captures(line) {
            while !stack.is_empty() {
                close(&mut stack, worker, &mut rows, &mut budget)?
            }
            worker = item[3].parse()?;
            let n = item[2].parse::<u64>()?;
            rows.push(json!({"kind":"macos.sample.thread","worker":worker,"label":item[4].trim(),"inclusive":n,"line":location}));
            stack.push(Node {
                indent: item[1].len(),
                frame: Value::Null,
                inclusive: n,
                remaining: n,
                line: location,
                bytes: 0,
            });
            continue;
        }
        let item = frame
            .captures(line)
            .with_context(|| format!("unrecognized call graph entry on line {location}"))?;
        let indent = item[1].len();
        while stack.last().is_some_and(|n| n.indent >= indent) {
            close(&mut stack, worker, &mut rows, &mut budget)?
        }
        ensure!(stack.len() < 1025, "native stack too deep");
        let parent = stack.last_mut().context("frame outside thread")?;
        let count = item[2].parse::<u64>()?;
        parent.remaining = parent
            .remaining
            .checked_sub(count)
            .context("children exceed parent sample count")?;
        let mut addresses = vec![];
        let mut truncated = false;
        for part in item[6].split(',') {
            if part.trim() == "..." {
                truncated = true
            } else {
                addresses.push(address(part)?);
            }
        }
        let pc = *addresses.first().context("missing frame address")?;
        let offsets = item
            .get(5)
            .into_iter()
            .flat_map(|s| s.as_str().split(','))
            .map(|n| n.trim().parse::<u64>().ok());
        let offset = offsets.clone().next().flatten();
        let start = offset.and_then(|n| pc.checked_sub(n)).unwrap_or(pc);
        let name = item[3].trim();
        // An abbreviated aggregate can still identify a producer-reported
        // function when every visible PC and offset gives the same start.
        // Never infer an inline location from the incomplete list.
        let mut offsets = offsets;
        let named_start = !matches!(name, "???" | "<unknown>")
            && addresses
                .iter()
                .all(|pc| offsets.next().flatten().and_then(|n| pc.checked_sub(n)) == Some(start));
        let image = mappings.range(..=pc).next_back().filter(|(lo, (hi, _))| {
            (!truncated || (named_start && **lo <= start))
                && addresses.iter().all(|v| *lo <= v && v <= hi)
        });
        let mut f = json!({"name":(!matches!(name,"???"|"<unknown>")).then_some(name),
            "module":item[4].trim(),"build":image.map(|(_,(_,uuid))|uuid),"mapping":image.map(|(base,_)|base),
            "id":[item[4].trim(),start,name],"address":pc,"addresses":addresses,"addresses_truncated":truncated,
            "resolution":"producer reported","report_line":location});
        if let Some(arch) = process_arch {
            f["process_arch"] = json!(arch);
        }
        if let Some((file, line)) = item
            .get(7)
            .and_then(|source| source.as_str().rsplit_once(':'))
            && let Ok(line) = line.parse::<u64>()
        {
            f["file"] = json!(file);
            f["line"] = json!(line);
        }
        let size = serde_json::to_vec(&f)?.len();
        stack.push(Node {
            indent,
            frame: f,
            inclusive: count,
            remaining: count,
            line: location,
            bytes: size,
        });
        frame_count += 1;
    }
    while !stack.is_empty() {
        close(&mut stack, worker, &mut rows, &mut budget)?
    }
    ensure!(
        frame_count > 0,
        "sample report contains no call graph frames"
    );
    Ok(rows)
}

#[cfg(test)]
mod tests {
    #[test]
    fn aggregate_build_requires_all_reported_addresses_in_one_mapping() {
        let frame = |addresses: &str| {
            let report = format!(
                "Report Version: 7\nCall graph:\n    2 Thread_1\n    + 2 measured  (in probe)  [{addresses}]\nBinary Images:\n  0x1000 - 0x1fff probe <AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE> /tmp/probe\n  0x2000 - 0x2fff probe <AAAAAAAA-BBBB-CCCC-DDDD-FFFFFFFFFFFF> /tmp/other\n"
            );
            let mut rows = super::sample(report.as_bytes()).unwrap();
            rows.pop().unwrap()["stack"][0].take()
        };
        assert_eq!(frame("0x1000, 0x1fff")["mapping"], 0x1000);
        for addresses in [
            "0x1fff, 0x2000",
            "0x2010, 0x1010",
            "0x1010, 0x9876",
            "0x1020, ...",
        ] {
            let raw = frame(addresses);
            assert_eq!(raw["name"], "measured");
            assert!(raw["build"].is_null());
            assert!(raw["mapping"].is_null());
        }
    }

    #[test]
    fn explicitly_missing_images_preserve_each_thread_block_without_a_build() {
        let graph = "Report Version: 7\nCall graph:\n    2 Thread_1: Main Thread\n    + 2 _dyld_start  (in dyld) + 0  [0x1010]\n    3 Thread_1\n      3 measured  (in probe) + 8  [0x2020]  probe.c:4\n";
        assert!(super::sample(graph.as_bytes()).is_err());
        let report = format!("{graph}\nBinary images description not available\n\n");
        let rows = super::sample(report.as_bytes()).unwrap();
        assert!(rows[0]["images_unavailable"].is_string());
        let frames = rows
            .iter()
            .filter(|r| r["kind"] == "macos.sample.aggregate")
            .collect::<Vec<_>>();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[1]["value"], 3);
        assert_eq!(frames[1]["stack"][0]["name"], "measured");
        assert_eq!(frames[1]["stack"][0]["line"], 4);
        assert!(frames[1]["stack"][0]["build"].is_null());
        assert!(frames[1]["stack"][0]["mapping"].is_null());
    }

    #[test]
    fn stripped_image_offsets_are_not_function_offsets() {
        let input=b"Report Version: 7\nCall graph:\n    2 Thread_1\n    + 2 ???  (in deno)  load address 0x1000 + 0x20  [0x1020]\nBinary Images:\n  0x1000 - 0x2000 deno <AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE> /usr/bin/deno\n";
        let rows = super::sample(input).unwrap();
        let frame = &rows.last().unwrap()["stack"][0];
        assert_eq!(frame["address"], 0x1020);
        assert!(frame["name"].is_null());
        assert_eq!(frame["id"][1], 0x1020);
    }
}
