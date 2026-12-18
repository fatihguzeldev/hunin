use super::uuid_regex;
use crate::native::{AggregateStack, Frame, Image, Language, Profile, SourceLocation};
use crate::process::{Error, ErrorKind, Result};
use regex::Regex;
use std::{collections::BTreeMap, path::PathBuf, sync::OnceLock};

pub fn parse_sample(text: &str, language: Language) -> Result<Profile> {
    if text.len() > 64 * 1024 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "sample report exceeds 64 mib",
        ));
    }
    static IMAGE: OnceLock<Regex> = OnceLock::new();
    static STACK: OnceLock<Regex> = OnceLock::new();
    static THREAD: OnceLock<Regex> = OnceLock::new();
    let image_re = IMAGE.get_or_init(|| {
        Regex::new(r"^\s*(0x[[:xdigit:]]+)\s+-\s+(0x[[:xdigit:]]+)\s+.*?<([[:xdigit:]-]+)>\s+(.+)$")
            .unwrap()
    });
    let stack_re = STACK.get_or_init(|| Regex::new(r"^(?P<indent>[ +|:!]*)?(?P<count>[0-9]+) (?P<function>.+?)\s+\(in (?P<module>.+?)\)(?: \+ [^\[]+)?\s+\[(?P<addresses>[^\]]+)\](?:\s+(?P<source>.+))?$").unwrap());
    let thread_re = THREAD.get_or_init(|| Regex::new(r"^\s*[0-9]+ Thread_([0-9]+).*$").unwrap());
    let mut header = BTreeMap::new();
    let mut images = Vec::new();
    let mut aggregates = Vec::new();
    let mut in_graph = false;
    let mut in_images = false;
    let mut thread_id = None;
    let mut parents: Vec<(usize, u64)> = Vec::new();
    for line in text.lines() {
        if line.len() > 65_536 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "sample line exceeds 64 kib",
            ));
        }
        if line == "Call graph:" {
            in_graph = true;
            continue;
        }
        if line.starts_with("Total number in stack") || line.starts_with("Sort by top") {
            in_graph = false;
        }
        if line == "Binary Images:" {
            in_graph = false;
            in_images = true;
            continue;
        }
        if in_images {
            if line.trim().is_empty() {
                continue;
            }
            let captures = image_re.captures(line).ok_or_else(|| {
                Error::new(
                    ErrorKind::UnsupportedFormat,
                    "unrecognized sample image row",
                )
            })?;
            if !uuid_regex().is_match(&captures[3]) {
                return Err(Error::invalid("invalid sample image uuid"));
            }
            let load = hex(&captures[1])?;
            let end = hex(&captures[2])?;
            if end < load {
                return Err(Error::invalid("sample image range is reversed"));
            }
            images.push(Image {
                path: PathBuf::from(captures[4].trim()),
                architecture: header.get("Code Type").cloned().unwrap_or_default(),
                identity_kind: "mach_uuid".into(),
                identity: captures[3].to_ascii_uppercase(),
                load_address: load,
                file_offset: 0,
                mapped_virtual_address: None,
                end_address: Some(end),
            });
            if images.len() > 100_000 {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "too many sample images",
                ));
            }
        } else if in_graph {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(captures) = thread_re.captures(line) {
                thread_id = Some(
                    captures[1]
                        .parse()
                        .map_err(|_| Error::invalid("sample thread id overflow"))?,
                );
                parents.clear();
                continue;
            }
            let captures = stack_re.captures(line).ok_or_else(|| {
                Error::new(
                    ErrorKind::UnsupportedFormat,
                    format!("unrecognized sample callgraph row: {line}"),
                )
            })?;
            let indent = captures
                .name("indent")
                .map(|m| m.as_str().len())
                .unwrap_or(0);
            while parents.last().is_some_and(|(depth, _)| *depth >= indent) {
                parents.pop();
            }
            let mut addresses = Vec::new();
            let mut truncated = false;
            for address in captures["addresses"].split(',') {
                if address.trim() == "..." {
                    truncated = true;
                } else {
                    addresses.push(hex(address.trim())?);
                }
            }
            if addresses.is_empty() {
                return Err(Error::invalid("sample stack has no address"));
            }
            let source = captures
                .name("source")
                .and_then(|value| value.as_str().rsplit_once(':'))
                .and_then(|(file, line)| {
                    Some(SourceLocation {
                        file: file.into(),
                        line: line.parse().ok()?,
                        column: None,
                    })
                });
            let id = aggregates.len() as u64;
            aggregates.push(AggregateStack {
                id,
                parent: parents.last().map(|(_, id)| *id),
                thread_id,
                count: captures["count"]
                    .parse()
                    .map_err(|_| Error::invalid("sample count overflow"))?,
                frame: Frame {
                    address: addresses[0],
                    alternate_addresses: addresses[1..].to_vec(),
                    addresses_truncated: truncated,
                    image: None,
                    function: Some(captures["function"].trim().into()),
                    reported_function: Some(captures["function"].trim().into()),
                    inline_sites: Vec::new(),
                    source,
                    resolution: "producer_reported".into(),
                },
            });
            parents.push((indent, id));
            if aggregates.len() > 1_000_000 || parents.len() > 1024 {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "sample callgraph exceeds record/depth budget",
                ));
            }
        } else if let Some((key, value)) = line.split_once(':')
            && !key.trim().is_empty()
            && header.len() < 256
        {
            header.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    if header.get("Report Version").map(String::as_str) != Some("7") {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            "only sample report version 7 is implemented",
        ));
    }
    if aggregates.is_empty() || images.is_empty() {
        return Err(Error::invalid(
            "sample report lacks callgraph or image records",
        ));
    }
    for node in &mut aggregates {
        node.frame.image = images.iter().position(|image| {
            image.load_address <= node.frame.address
                && image
                    .end_address
                    .is_some_and(|end| node.frame.address <= end)
        });
    }
    Ok(Profile {
 schema: "macos.sample.aggregate.v7".into(),
producer: "sample".into(),
language,
images,
samples: Vec::new(),
aggregates,
clock: None,
ticks_per_second: 1_000_000_000,
period: None,
start: None,
end: None,
issues: vec!["aggregate thread-stack counts have no individual timestamps or on-cpu attribution; collapsed address lists may be truncated by the producer".into()],
metadata: serde_json::to_value(header).map_err(|e| Error::invalid(e.to_string()))?,
})
}

fn hex(value: &str) -> Result<u64> {
    u64::from_str_radix(value.strip_prefix("0x").unwrap_or(value), 16)
        .map_err(|_| Error::invalid("invalid native address"))
}
