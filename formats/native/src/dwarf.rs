// DWARF readers receive bounded bytes from the capture owner. Neither an
// object pathname nor a split-DWARF reference authorizes a filesystem read.
use addr2line::Context as LineContext;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use gimli::{Dwarf, EndianArcSlice, RunTimeEndian};
use object::{BinaryFormat, Object, ObjectSection, ObjectSegment};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};

pub mod macho;

type Reader = EndianArcSlice<RunTimeEndian>;

struct Load {
    offset: u64,
    file_size: u64,
    address: u64,
    memory_size: u64,
}

pub struct Symbols {
    context: LineContext<Reader>,
    pub build: Option<String>,
    pub arch: String,
    pub sha256: String,
    pub slice: Option<Value>,
    pub(crate) text: Option<(u64, u64)>,
    executable: Vec<Load>,
}

pub fn demangle(name: &str) -> String {
    addr2line::demangle_auto(name.into(), None).into_owned()
}

impl Symbols {
    pub fn macho(bytes: &[u8]) -> Result<Self> {
        Self::read(bytes, BinaryFormat::MachO)
    }

    pub(crate) fn macho_files(bytes: &[u8]) -> Result<Vec<Self>> {
        macho::slices(bytes)?.iter().map(|s| s.symbols()).collect()
    }

    pub fn elf(bytes: &[u8]) -> Result<Self> {
        Self::read(bytes, BinaryFormat::Elf)
    }

    /// Map a file offset only when exactly one executable PT_LOAD covers it.
    pub fn executable_pc(&self, offset: u64) -> Option<u64> {
        let (start, base) = self.executable_load(offset)?;
        base.checked_add(offset - start)
    }

    pub fn executable_load(&self, offset: u64) -> Option<(u64, u64)> {
        let mut matches = self.executable.iter().filter(|s| {
            offset
                .checked_sub(s.offset)
                .is_some_and(|n| n < s.file_size && n < s.memory_size)
        });
        let load = matches.next()?;
        matches
            .next()
            .is_none()
            .then_some((load.offset, load.address))
    }

    // objcopy may preserve executable segment headers but discard their
    // contents or change file offsets. Only virtual ranges are comparable.
    pub(crate) fn matches_load(&self, base: u64, pc: u64) -> bool {
        let mut loads = self
            .executable
            .iter()
            .filter(|s| pc.checked_sub(s.address).is_some_and(|n| n < s.memory_size));
        loads.next().is_some_and(|s| s.address == base) && loads.next().is_none()
    }

    fn read(bytes: &[u8], format: BinaryFormat) -> Result<Self> {
        ensure!(bytes.len() <= 64 << 20, "native file exceeds 64 MiB");
        let object = object::File::parse(bytes)?;
        ensure!(object.format() == format, "unexpected native file format");
        let arch = format!("{:?}", object.architecture());
        let build = match format {
            BinaryFormat::Elf => object
                .build_id()?
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .map(|id| id.iter().map(|b| format!("{b:02x}")).collect()),
            BinaryFormat::MachO => Some(
                uuid::Uuid::from_bytes(object.mach_uuid()?.context("missing dSYM UUID")?)
                    .to_string()
                    .to_ascii_uppercase(),
            ),
            _ => unreachable!(),
        };
        let text = object
            .segments()
            .find(|s| s.name().ok().flatten() == Some("__TEXT"))
            .map(|s| (s.address(), s.size()));
        let executable = object
            .segments()
            .filter_map(|segment| {
                let object::SegmentFlags::Elf { p_flags } = segment.flags() else {
                    return None;
                };
                let (start, size) = segment.file_range();
                (p_flags & object::elf::PF_X != 0).then_some(Load {
                    offset: start,
                    file_size: size,
                    address: segment.address(),
                    memory_size: segment.size(),
                })
            })
            .collect();
        let endian = if object.is_little_endian() {
            RunTimeEndian::Little
        } else {
            RunTimeEndian::Big
        };
        let mut remaining = 64usize << 20;
        let dwarf = Dwarf::load(|id| -> Result<Reader> {
            let data = match object.section_by_name(id.name()) {
                Some(section) => section.data()?,
                None => &[],
            };
            remaining = remaining
                .checked_sub(data.len())
                .context("DWARF section limit")?;
            Ok(Reader::new(Arc::from(data), endian))
        })?;
        Ok(Self {
            build,
            arch,
            text,
            executable,
            sha256: format!("{:x}", Sha256::digest(bytes)),
            slice: None,
            context: LineContext::from_dwarf(dwarf)?,
        })
    }

    pub fn lookup(&self, address: u64) -> Result<Option<Value>> {
        let unit = self.context.find_dwarf_and_unit(address).skip_all_loads();
        let mut frames = self.context.find_frames(address).skip_all_loads()?;
        let mut chain = Vec::new();
        let mut remaining = 64usize << 10;
        while let Some(frame) = frames.next()? {
            ensure!(chain.len() < 128, "DWARF inline chain too deep");
            let die = frame
                .dw_die_offset
                .and_then(|v| v.to_debug_info_offset(&unit?.unit.header))
                .map(|o| o.0);
            let raw = frame.function.as_ref().map(|n| n.raw_name()).transpose()?;
            let file = frame.location.as_ref().and_then(|l| l.file);
            remaining = remaining
                .checked_sub(raw.as_ref().map_or(0, |n| n.len()) + file.map_or(0, str::len))
                .context("DWARF name limit")?;
            let name = raw.as_deref().map(demangle);
            remaining = remaining
                .checked_sub(name.as_ref().map_or(0, String::len))
                .context("demangled name limit")?;
            let line = frame
                .location
                .as_ref()
                .and_then(|l| l.line)
                .filter(|&n| n != 0);
            let column = frame
                .location
                .as_ref()
                .and_then(|l| l.column)
                .filter(|&n| n != 0);
            chain.push(
                json!({"name":name,"reported_name":raw,"file":file,"line":line,"column":column,"die":die}),
            );
        }
        chain.reverse();
        let Some(inner) = chain.last() else {
            return Ok(None);
        };
        let mut fields = json!({"name":inner["name"],"reported_name":inner["reported_name"],"file":inner["file"],
            "line":inner["line"],"column":inner["column"],"inline_chain":chain,
            "debug_die":inner["die"],"debug_sha256":self.sha256,"virtual_address":address,"build":self.build,"arch":self.arch,
            "resolution":"DWARF"});
        if let Some(slice) = &self.slice {
            fields["debug_slice"] = slice.clone();
        }
        Ok(Some(fields))
    }
}

pub fn apply(frame: &mut Value, fields: Value) {
    let Value::Object(fields) = fields else {
        return;
    };
    if fields.contains_key("debug_sha256")
        && let Some(object) = frame.as_object_mut()
    {
        object.remove("debug_slice");
    }
    // A file, line and column are one location. Never combine a
    // partially known DWARF location with a producer's line or column.
    if fields.get("file").is_some_and(Value::is_string) {
        for key in ["file", "line", "column"] {
            if !frame[key].is_null() {
                frame["original"][key] = frame[key].take();
            }
        }
    }
    for (key, value) in &fields {
        if value.is_null()
            || (matches!(key.as_str(), "line" | "column")
                && !fields.get("file").is_some_and(Value::is_string))
        {
            continue;
        }
        if key == "name" && !frame[key].is_null() && frame[key] != *value {
            frame["original"][key] = frame[key].clone();
        }
        frame[key] = value.clone();
    }
}

fn debug_files(bindings: &Value) -> (BTreeMap<String, Symbols>, Vec<Value>) {
    let mut available = 32usize << 20;
    let mut candidates = BTreeMap::new();
    let mut reports = Vec::new();
    for input in bindings["dsym"].as_array().into_iter().flatten() {
        let mut report = json!({"path":input["path"],"sha256":input["sha256"]});
        let result = (|| -> Result<Vec<Symbols>> {
            let data = input["base64"]
                .as_str()
                .context("dSYM unavailable or exceeds budget")?;
            ensure!(data.len() <= available.div_ceil(3) * 4, "dSYM input limit");
            let bytes = STANDARD.decode(data)?;
            available = available
                .checked_sub(bytes.len())
                .context("dSYM size limit")?;
            let files = Symbols::macho_files(&bytes)?;
            ensure!(
                files.iter().all(|s| input["sha256"] == s.sha256),
                "dSYM changed after preparation"
            );
            ensure!(
                files.iter().all(|s| s.text.is_some()),
                "missing dSYM __TEXT segment"
            );
            Ok(files)
        })();
        let files = match result {
            Ok(files) => files,
            Err(e) => {
                report["reason"] = json!(e.to_string());
                reports.push(report);
                continue;
            }
        };
        for symbols in files {
            let mut report = report.clone();
            let uuid = symbols.build.clone().unwrap();
            report["uuid"] = json!(uuid);
            report["arch"] = json!(symbols.arch);
            if let Some(slice) = &symbols.slice {
                report["slice"] = slice.clone();
            }
            let slot = candidates.entry(uuid).or_insert_with(|| Some(symbols));
            if slot.as_ref().is_none_or(|s| s.sha256 != input["sha256"]) {
                *slot = None;
                report["reason"] = json!("conflicting dSYM files");
            }
            reports.push(report);
        }
    }
    (
        candidates
            .into_iter()
            .filter_map(|(k, v)| Some((k, v?)))
            .collect(),
        reports,
    )
}

pub fn sample(bytes: &[u8], bindings: Option<&Value>) -> Result<Vec<Value>> {
    let mut rows = crate::sample(bytes)?;
    if let Some(binding) = bindings.filter(|b| b["pid"].is_u64()) {
        let reported = rows[0]["metadata"]["Process"]
            .as_str()
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.rsplit_once('['))
            .and_then(|(_, id)| id.parse::<u32>().ok());
        if reported.is_some_and(|pid| pid > 0 && binding["pid"] == pid) {
            for row in &mut rows {
                row["pid"] = binding["pid"].clone();
                if binding["target"].is_string() {
                    row["target"] = binding["target"].clone();
                }
            }
            if !binding["target"].is_string() {
                rows[0]["target_unverified"] =
                    json!("process lifetime not verified after sampling");
            }
        } else {
            rows[0]["target_unverified"] = json!("missing or mismatched sample process ID");
        }
    }
    let Some(binding) = bindings.filter(|b| b["dsym"].is_array()) else {
        return Ok(rows);
    };
    let (files, mut reports) = debug_files(binding);
    let mut matches = BTreeMap::new();
    let mut budget = 16usize << 20;
    for frame in rows.iter_mut().flat_map(|r| {
        r.get_mut("stack")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
    }) {
        let Some(debug) = frame["build"].as_str().and_then(|id| files.get(id)) else {
            continue;
        };
        if frame["process_arch"].is_string() && frame["process_arch"] != debug.arch {
            continue;
        }
        let (text, len) = debug.text.unwrap();
        let uuid = debug.build.as_ref().unwrap();
        let count = matches.entry(uuid.as_str()).or_insert(0usize);
        // An aggregate with multiple reported PCs cannot be assigned to
        // the file and line of just its first address.
        if frame["addresses_truncated"] == true
            || frame["addresses"].as_array().is_none_or(|s| s.len() != 1)
        {
            continue;
        }
        let pc = frame["address"].as_u64().unwrap();
        let load = frame["mapping"].as_u64().unwrap();
        let Some(offset) = pc.checked_sub(load).filter(|&n| n < len) else {
            continue;
        };
        let Some(address) = text.checked_add(offset) else {
            continue;
        };
        if let Ok(Some(fields)) = debug.lookup(address) {
            let Some(left) = budget.checked_sub(serde_json::to_vec(&fields)?.len()) else {
                rows[0]["debug_limit"] = json!(true);
                break;
            };
            budget = left;
            frame["slide"] = json!(i64::try_from(load as i128 - text as i128).ok());
            apply(frame, fields);
            *count += 1;
        }
    }
    for report in &mut reports {
        if report.get("reason").is_none() && rows[0]["debug_limit"] == true {
            report["reason"] = json!("DWARF projection budget exceeded");
        }
        if report.get("reason").is_none() {
            if let Some(n) = report["uuid"].as_str().and_then(|id| matches.get(id)) {
                report["resolved_frames"] = json!(n);
            } else {
                report["reason"] = json!("no unambiguous dSYM for a sampled image UUID");
            }
        }
    }
    rows[0]["debug_inputs"] = json!(reports);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_binding_requires_a_matching_process_and_lifetime() {
        let input=b"Process: work [75]\nReport Version: 7\nCall graph:\n    2 Thread_1\n    + 2 foo  (in work) + 1  [0x1020]\nBinary images description not available\n";
        let bound = sample(input, Some(&json!({"pid":75,"target":"macos:75:live"}))).unwrap();
        assert!(
            bound
                .iter()
                .all(|v| v["target"] == "macos:75:live" && v["pid"] == 75)
        );
        for binding in [
            json!({"pid":76,"target":"macos:76:other"}),
            json!({"pid":75}),
        ] {
            let unresolved = sample(input, Some(&binding)).unwrap();
            assert!(unresolved.iter().all(|v| v.get("target").is_none()));
            assert!(unresolved[0]["target_unverified"].is_string());
        }
        assert!(
            sample(input, None)
                .unwrap()
                .iter()
                .all(|v| v.get("pid").is_none() && v.get("target").is_none())
        );
    }

    #[test]
    fn malformed_and_changed_debug_inputs_leave_raw_addresses_intact() {
        let input=b"Report Version: 7\nCall graph:\n    2 Thread_1\n    + 2 ???  (in probe)  load address 0x1000 + 0x20  [0x1020]\nBinary Images:\n  0x1000 - 0x2000 probe <AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE> /tmp/probe\n";
        let binding = json!({"dsym":[{"base64":"!!!"},{"base64":"AAAA"}]});
        let rows = sample(input, Some(&binding)).unwrap();
        let reports = rows[0]["debug_inputs"].as_array().unwrap();
        assert_eq!(reports.len(), 2);
        assert!(reports.iter().all(|r| r["reason"].is_string()));
        let frame = &rows.last().unwrap()["stack"][0];
        assert!(frame["name"].is_null());
        assert!(frame["line"].is_null());
        assert_eq!(frame["address"], 0x1020);
        let mut overlap = input.to_vec();
        overlap
            .extend(b"  0x1010 - 0x1200 other <BBBBBBBB-BBBB-CCCC-DDDD-EEEEEEEEEEEE> /tmp/other\n");
        assert!(sample(&overlap, None).is_err());
        let mut original = json!({"file":"other.c","line":43,"column":4});
        apply(&mut original, json!({"file":"probe.c","line":null}));
        assert_eq!(original["file"], "probe.c");
        assert!(original["line"].is_null() && original["column"].is_null());
        assert_eq!(
            original["original"],
            json!({"file":"other.c","line":43,"column":4})
        );
        assert!(Symbols::elf(b"\x7fELF").is_err());
        assert!(demangle("_Z9calculatei").contains("calculate(int)"));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[ignore = "requires cc with optimized DWARF generation, dsymutil on macOS"]
    fn optimized_inline_locations_require_the_matching_build() {
        use object::ObjectSymbol;
        use std::{fs, process::Command};
        let dir = tempfile::tempdir().unwrap();
        let compile = |bias: u32| {
            let code = format!(
                "volatile int sink;\nstatic inline __attribute__((always_inline)) int detail(int x) {{\n sink=x;\n return sink+{bias};\n}}\n__attribute__((noinline)) int measured(int x) {{return detail(x);}}\n"
            );
            fs::write(dir.path().join("probe.c"), code).unwrap();
            assert!(
                Command::new("cc")
                    .current_dir(dir.path())
                    .args(["-g", "-O2", "-fPIC", "-shared", "probe.c", "-o", "probe"])
                    .status()
                    .unwrap()
                    .success()
            );
            let binary = fs::read(dir.path().join("probe")).unwrap();
            let file = object::File::parse(&*binary).unwrap();
            let start = file
                .symbols()
                .find(|s| {
                    s.name()
                        .is_ok_and(|n| n.trim_start_matches('_') == "measured")
                })
                .unwrap()
                .address();
            #[cfg(target_os = "macos")]
            let bytes = {
                let path = dir.path().join("probe.dSYM/Contents/Resources/DWARF/probe");
                if !path.is_file() {
                    assert!(
                        Command::new("dsymutil")
                            .current_dir(dir.path())
                            .arg("probe")
                            .status()
                            .unwrap()
                            .success()
                    );
                }
                fs::read(path).unwrap()
            };
            #[cfg(target_os = "linux")]
            let bytes = binary.clone();
            let debug = Symbols::read(&bytes, file.format()).unwrap();
            #[cfg(target_os = "macos")]
            assert_eq!(
                debug.build.as_ref().unwrap(),
                &uuid::Uuid::from_bytes(file.mach_uuid().unwrap().unwrap())
                    .to_string()
                    .to_ascii_uppercase()
            );
            (start, debug, bytes)
        };
        let (start, debug, bytes) = compile(1);
        let (pc, result) = (start..start + 64)
            .find_map(|pc| {
                let result = debug.lookup(pc).unwrap()?;
                (result["name"] == "detail"
                    && result["line"].is_u64()
                    && result["inline_chain"].as_array()?.len() >= 2)
                    .then_some((pc, result))
            })
            .expect("missing inline location");
        assert_eq!(result["inline_chain"][0]["name"], "measured");
        assert!(result["file"].as_str().unwrap().ends_with("probe.c"));
        assert_eq!(
            result["debug_sha256"],
            format!("{:x}", Sha256::digest(&bytes))
        );
        assert_eq!(result["virtual_address"], pc);
        let (_, other, other_bytes) = compile(97);
        assert_ne!(other.sha256, debug.sha256);
        assert_ne!(bytes, other_bytes);
        #[cfg(target_os = "macos")]
        {
            let uuid = debug.build.as_ref().unwrap();
            let slide = 0x420000u64;
            let load = debug.text.unwrap().0 + slide;
            let hi = load + debug.text.unwrap().1 - 1;
            let report = format!(
                "Report Version: 7\nCall graph:\n    2 Thread_1\n    + 2 ???  (in probe)  [0x{:x}]\nBinary Images:\n  0x{load:x} - 0x{hi:x} probe <{uuid}> /tmp/probe\n",
                pc + slide
            );
            let decode = |sha: &str, data: &[u8]| {
                let binding = json!({"dsym":[{"base64":STANDARD.encode(data),"sha256":sha}]});
                sample(report.as_bytes(), Some(&binding))
                    .unwrap()
                    .pop()
                    .unwrap()["stack"][0]
                    .clone()
            };
            let frame = decode(&debug.sha256, &bytes);
            assert_eq!(frame["slide"], slide);
            assert_eq!(frame["name"], "detail");
            assert_eq!(frame["address"], pc + slide);
            assert_eq!(frame["line"], result["line"]);
            assert!(decode(&other.sha256, &other_bytes)["line"].is_null());
            assert!(decode(&other.sha256, &bytes)["line"].is_null());
            let wrong = if debug.arch == "Aarch64" {
                "X86-64"
            } else {
                "ARM64"
            };
            let wrong = format!("Code Type: {wrong}\n{report}");
            let binding =
                json!({"dsym":[{"base64":STANDARD.encode(&bytes),"sha256":debug.sha256}]});
            let mut rejected = sample(wrong.as_bytes(), Some(&binding)).unwrap();
            let frame = &rejected.last().unwrap()["stack"][0];
            assert_eq!(frame["address"], pc + slide);
            assert!(frame["line"].is_null());
            assert!(crate::symbols::symbolize(&mut rejected, "macho-debug", &bytes).is_err());
        }
    }
}
